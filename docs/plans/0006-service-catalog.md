# 0006 — One-click service catalog

**Status: APPROVED (2026-12-22) by the owner ("a Coolify-style one-click service catalog, written from scratch"). Units 1–8 implemented. Nine templates ran against real Docker (see Verification); the others are verified against their official docs and registries only.**

## Context

Today a service is created from an image by hand: name, image, port, env, secrets, volumes, probe, strategy (`POST /projects/{project}/services`, the dashboard's service form, `zefir services create`). Running a database or a popular app means knowing its image, tag, data path, the env variables it reads at first start and how to wire it to a database. The owner wants a catalog: pick PostgreSQL, WordPress or n8n, enter a project name and a domain, and get it running.

What exists (read on 2026-12-22, commit `bbf57b6`):

- **Networking.** Every service container joins its project network `zefir-p-<project>` with its **service name as DNS alias** (`crates/zefir-agent/src/spec.rs::attachments`), so siblings reach each other as `db:5432`. Public services also join `zefir-edge` (Caddy reaches them by container name). Internal services never join the edge and no container publishes host ports. **Cross-project access:** internal services of another project are unreachable (separate bridge networks); public services of different projects share `zefir-edge` and can reach each other's HTTP port by container name (`docs/networking.md#isolation-model`). Bridge networks are per node: services of one project placed on different nodes cannot reach each other.
- **Secrets** are sealed at rest, write-only through the API, injected as env variables whose name is the secret key, at project scope (shared, referenced by key) or service scope.
- **The only "show once" plaintext the API returns** are values Zefir itself generates for the caller: API tokens, enrollment tokens and webhook secrets at creation.
- **Services have no command override** (`ContainerSpec.cmd` is only used for migration containers). Several images need one (Redis's password, ntfy's `serve`).
- **Volumes** are named Docker volumes or bind mounts; Docker volume names are host-global and are never deleted by Zefir.
- **Deploys** are asynchronous rollouts (`ControlPlane::deploy` → `Rollout`, polled with `rollout(id)`); a deploy waits for the probe.

### Scope

In scope: a declarative template format, ~40 embedded templates verified against official docs, the API to list/show/instantiate templates, a `zefir catalog` CLI, the dashboard's "New service" with three paths (From image, Database, Catalog), connection info for databases, validation tests over every template, Docker integration tests for a subset, docs.

Out of scope: user-supplied (uploaded) templates, template upgrades of existing instances (bumping the tag is an ordinary deploy), backups, multi-node templates, non-HTTP public ports.

## Design

### Template format (TOML, `crates/zefir-control/catalog/<id>.toml`)

One file per template, embedded at compile time (`include_str!` in a list; a test fails when a file in the directory is not listed). Reference in `docs/catalog.md`. Summary:

```toml
id = "wordpress"                 # = file name
name = "WordPress"
category = "cms"                 # fixed list (database, cms, automation, analytics, ...)
website = "https://wordpress.org"
docs = "https://hub.docker.com/_/wordpress"   # the official doc it was verified against
tags = ["blog"]

[description]                    # every UI language (en, es) is required
en = "..."
es = "..."

[[inputs]]                       # extra values asked at creation, used as ${input.<key>}
key = "admin_email"
kind = "email"                   # text | email
label = { en = "Admin email", es = "Correo del administrador" }

[secrets.db_password]            # generated at instantiation, never written in the file
length = 32
charset = "alphanumeric"         # alphanumeric | hex | base64url

[[services]]
name = "db"                      # service name = DNS alias in the project network
image = "mysql:9.7.4"            # exact version tag; never `latest` or a bare major
port = 3306
public = false                   # true: HTTP routed by Caddy on the domain asked at creation
strategy = "stop-first"
tier = "critical"
depends_on = []
command = ["..."]                # optional argv override
volumes = [{ source = "data", target = "/var/lib/mysql" }]
probe = { kind = "tcp" }         # or { kind = "http", path = "/health" }
[services.env]                   # plain values: may use ${domain}, ${input.*}, ${project}
[services.secret_env]            # sealed values: may also use ${secret.*}
[services.connection]            # databases: what a client needs (scheme, user, password secret, database, port, params)
```

Rules enforced by the loader (every load) and the validation test (every template): TOML parses with unknown fields refused; the id matches the file name; image references parse and carry an exact tag (not `latest`, not a bare major like `8`); no plain env value references a secret and no `secret_env` is a literal without a `${secret.*}` reference when its key looks like a password/key/token; every `${secret.x}`, `${input.x}`, `depends_on` and `connection.password` reference exists; no dependency cycle; ports are 1–65535; at most one public service; databases are `stop-first`; every volume target is absolute and every source a valid volume name; service names are valid slugs and unique; descriptions/labels exist in every UI language.

Excluded by policy: anything that needs the Docker socket, privileged mode, host networking, extra capabilities, devices, or a non-HTTP public port for its core function; anything shipping a fixed default admin password that cannot be changed by env; images without exact version tags.

### Domain (`zefir-domain`)

- `Service.command: Option<Vec<String>>`: argv override of service (and candidate) containers; validated like `migrate_cmd`. Persisted in `cp.db` (migration `0015`), the agent's desired state, the protocol (`Service.command = 21`, backward compatible: an old agent ignores it) and the API (`command` in the service body; absent keeps).
- `Service.connection: Option<ServiceConnection>`: Control Plane metadata, like `placement` (agents get services without it). `ServiceConnection { scheme, username, port, database, params, password_secret }`. `ServiceConnection::url(host, password)` renders `scheme://user:password@host:port/database?params`; `display_url(host)` renders the same with the password replaced by `<password>`. Set only by the catalog (not part of the service body).

### Control Plane (`app/templates.rs`, `catalog/`)

- `Catalog::embedded()` loads and validates every template at startup (a broken template is a bug caught by the tests; the binary refuses to start rather than serve half a catalog).
- `instantiate(id, InstantiateInput { project, display_name, domain, node, inputs })`:
  1. validates inputs (slug, domain present iff the template has a public service, required inputs, email shape), and that the project does **not** exist (`409`): a template never writes into an existing project;
  2. generates every secret with the OS RNG (`getrandom`), renders env values;
  3. creates the project (display name defaulting to the template name), then each service: image, port, exposure, strategy, tier, probe (internal services probe their `port`), command, volumes renamed `<project>-<service>-<source>` (Docker volume names are host-global: two instances must never share data), placement `node:<name>` for every service when a node is chosen (all services of a template on one node: the project network is per node), plain env, `secret_env` as **service secrets**, and the connection metadata. For each service with a connection, the full URL is stored as a **project secret** `<SERVICE>_URL` (e.g. `DB_URL`): any service of the project can receive it by listing the key, without anyone seeing it.
  4. On any failure before deploying, the project is deleted again (nothing half-created stays).
  5. Deploys in dependency order in a background task: services are grouped in topological levels; each level is deployed (one rollout per service) and the next level starts only when every rollout of the previous one succeeded. A failed level stops the chain: the remaining services stay created but undeployed, and the failure is logged (`warn`) and visible in their deployment history; the operator deploys them by hand after fixing the cause.
  6. Returns `201` with the project, the services, the rollouts of the first level, and **the generated secrets in plaintext, once**.
- Progress: the dashboard and CLI poll the project's services and their latest deployment (`GET /projects/{project}/services` + `/deployments`), which already exist; no new state is persisted for an instantiation. If the Control Plane restarts mid-way, remaining services stay undeployed (documented).

### Secret reveal: shown once at creation (decision)

Options considered: (a) show the generated passwords once in the instantiation response; (b) a "reveal" endpoint requiring admin.

Decision: **(a)**. Rationale:
- It matches the existing semantics: Zefir already returns values it generates exactly once (API tokens, enrollment tokens, webhook secrets) and never again.
- (b) would be the first endpoint returning a stored secret's plaintext, breaking "secrets are never returned in plain text by the API" (`CLAUDE.md`, `docs/security.md`): a stolen admin session or token could then exfiltrate every database password at any time, instead of only those of instantiations it performs itself.
- Most consumers never need the password: services of the same project get the full connection URL through the `<SERVICE>_URL` project secret, and the service page shows a copyable URL with `<password>` as a placeholder.
- Losing it is recoverable by ordinary means (connect from a sibling service or `docker exec` into the database container and reset the password; or set a new secret and reinitialize).
Instantiation requires the `admin` scope (it creates projects and secrets, like the rest of the catalog routes). The response is never logged and the audit entry records `template.instantiate` without the body.

### API (admin scope; audited)

- `GET /api/v1/templates` → `[{id, name, category, description{en,es}, website, docs, tags, public, inputs, services:[{name, image, public}]}]`
- `GET /api/v1/templates/{id}` → the same object.
- `POST /api/v1/templates/{id}/instantiate` with `{"project", "display_name"?, "domain"?, "node"?, "inputs"?: {key: value}}` → `201 {project, services, rollouts, secrets: [{name, value}]}`.
- `GET /projects/{project}/services/{service}` gains `connection: {scheme, host, port, username, database, url}` (`url` with `<password>`), `command`.

### CLI

`zefir catalog list [--category c]`, `zefir catalog show <id>`, `zefir catalog deploy <id> <project> [--domain d] [--name "Display"] [--node n] [--input key=value]…` — prints the generated secrets once, then follows the deployments until every service is deployed or one fails (like `zefir deploy`).

### Dashboard

- "New service" on a project offers **From image** (the existing form), **Database** (the `database` category) and **Catalog** (all templates, search + category filter).
- Catalog grid → template detail (services, images, what is public) → form (project slug, display name prefilled with the template name, domain when needed, node, inputs) → result with the generated secrets shown once (`SecretOnce`) and a progress list of the project's services and their deployment status.
- Service page: a "Connection" card with the copyable URL (`<password>` placeholder) and a note on the `<SERVICE>_URL` project secret.
- Every string in English and Spanish (catalog parity test); template names stay untranslated, descriptions come from the template.

## Templates (first batch)

Verified on 2026-12-22 against each project's official docs and registry (tag existence checked through the registry APIs).

42 templates. Databases: PostgreSQL, MySQL, MariaDB, Redis, Valkey, MongoDB, ClickHouse. Plus: RabbitMQ, Meilisearch, Typesense, Adminer, pgAdmin, Ollama, Open WebUI, WordPress, Ghost, Directus, n8n, Activepieces, Plausible CE, Nextcloud, Mattermost, Keycloak, Metabase, listmonk, NocoDB, Docmost, Wiki.js, Uptime Kuma, Grafana, Prometheus, Gitea, Forgejo, Vaultwarden, ntfy, Gotify, Memos, linkding, Stirling-PDF, IT-Tools, SearXNG, Baserow. Images and tags: `docs/catalog.md#templates`.

Skipped (with reason):

| Product | Reason |
|---|---|
| MinIO | No maintained official image: community images stopped in October 2025, `minio/minio` is gone from Docker Hub and the GitHub repository is archived. |
| Strapi, PocketBase | No official Docker image (Strapi is a framework you build into your own image; PocketBase's docs say it has none). |
| Outline | Needs an external sign-in provider (OIDC, Slack, Google, SAML): no local accounts. |
| Umami | Fixed default login `admin` / `umami` that no variable changes (same rule as Mealie and Kanboard). |
| Appwrite, Supabase | Many services, several public routes and (Appwrite) the Docker socket for functions. |
| Portainer, Dozzle, Watchtower | Need the Docker socket, which Zefir never exposes. |
| Mealie, Kanboard | Fixed default admin password that no env variable changes: a public admin with a known password until someone logs in. |
| Vikunja | Runs as UID 1000 from a scratch image without its data directories: a fresh named volume is not writable and the format has no user override. |
| Excalidraw | Only `latest`/`sha-*` tags. |
| Docker Registry | Authentication needs an htpasswd file (no file mounts); without it, an open public registry. |
| Jellyfin, Navidrome | Need a host media library (bind mounts are out of scope for templates). |

## Delivery

Each line is one atomic commit that builds with `CARGO_BUILD_JOBS=4` and passes fmt, clippy and tests. Docs ship with the code they describe.

1. ✅ `docs(plans)`: this plan.
2. ✅ `feat(domain)`: `Service.command` end to end (domain validation, `cp.db` migration, agent desired state, protocol, container spec, API body/DTO, CLI model). Tests: validation, repository round-trip, wire round-trip, the service container runs the command (fake runtime), API keep/replace. Docs: `api.md`, `deployments.md`.
3. ✅ `feat(control)`: `ServiceConnection` (domain + `cp.db` column + DTO).
4. ✅ `feat(control)`: catalog format, loader, the templates, validation tests, `GET /templates[/{id}]`. Docs: `catalog.md`, `api.md`.
5. ✅ `feat(control)`: instantiation (secrets, project secrets, dependency-ordered deploys, rollback on failure), `POST /templates/{id}/instantiate`, audit action. Tests: API and use case with the recording fake agent and the in-process agent with the fake runtime (ordering, secrets once, project secret URL, conflict, invalid input, failure stops the chain, non-admin `403`).
6. ✅ `feat(cli)`: `zefir catalog`. Docs: `cli.md`.
7. ✅ `feat(web)`: New service (three paths), catalog grid/detail/form/progress, connection card, i18n. Docs: `dashboard.md`.
8. ✅ `test(control)`: Docker integration tests (`#[ignore]`): PostgreSQL, Redis, WordPress + MySQL, Uptime Kuma instantiated against the real agent, Docker and a test Caddy; healthy and reachable; cleanup. README features.

## Verification

- fmt, clippy, workspace tests before every commit; `npm run check/test/build` for unit 7.
- Integration tests by name with `-- --ignored`.
- Ran against real Docker and a test Caddy on 2026-12-23 (all passed): `catalog_postgresql_accepts_the_generated_password`, `catalog_redis_requires_the_generated_password`, `catalog_wordpress_reaches_its_database_behind_caddy`, `catalog_uptime_kuma_is_served_on_its_domain`, and `catalog_template_from_env` for Valkey, ntfy, Vaultwarden, Gitea and Memos. The images pulled were removed afterwards (the development machine's host disk is nearly full).
- Not verified here: the other 33 templates on real Docker (checked against official docs and registry APIs only), a real server with Let's Encrypt, and the dashboard in a browser (vitest, `svelte-check` and the build only).

## Risks

- **Reused volumes.** Zefir never deletes volumes; instantiating again with a deleted project's slug reuses its data, and databases ignore the new generated password (their env only applies on first initialization). Documented; the volume names include the project slug so a new slug always starts clean.
- **First user becomes admin** for several apps (Gitea, Forgejo, Uptime Kuma, Memos, Baserow): documented per template and in `catalog.md` (sign up right after deploying).
- **Image tags age.** Templates pin exact tags; updating a template is a one-line change verified by the validation test.

## Deviations

- **Umami and Outline skipped** (see the table): Umami ships a fixed `admin`/`umami` login, Outline has no local accounts.
- **Redis**: the official image reads no password variable, so the template runs `sh -c 'exec docker-entrypoint.sh redis-server --requirepass "$REDIS_PASSWORD"'` with `REDIS_PASSWORD` a sealed secret: the password never appears in the (plain) command, and the image's entrypoint still drops root. The Redis caches inside app templates (Activepieces, Docmost, NocoDB, Nextcloud) have no password; they are reachable from their project only (documented).
- **PostgreSQL 18.7** for the standalone template and the apps (19.0 was a month old and several apps document 18); Plausible keeps the Postgres 16 / ClickHouse 24.12 its official compose pins.
- **`command` keeps on absent** in a `PUT` (like `volumes`), so the dashboard's service form never drops a catalog service's command; `[]` removes it.
- **A service with a `connection` may be public** (RabbitMQ: management UI public, AMQP internal on `connection.port = 5672`); the rule "databases are `stop-first`" still applies.
- **`notes`** (localized) was added to the format: what to do after deploying (first sign-up, default users, limits), shown in the dashboard and the CLI.
- **Catalog reads need `admin`** like the rest of the catalog routes (the plan said so; recorded because listing templates reveals nothing sensitive and could be `read` later).
- **`catalog_template_from_env`**: an extra ignored test deploys any template named by `ZEFIR_CATALOG_TEMPLATE`, for checking new or updated templates.
- **Found while testing**: the official `postgres` image trusts loopback connections, so the integration test checks the password through the project network (`db:5432`), which also exercises service-name resolution.

## Follow-ups

- "Attach to service": copy a database's `<SERVICE>_URL` into another project's service without revealing it.
- User-defined templates directory.
