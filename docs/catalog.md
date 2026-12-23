# Service catalog

One-click templates for databases and popular self-hosted apps: pick
PostgreSQL, WordPress or n8n, enter a project name (and a domain for apps with
a web interface) and Zefir creates the project, its services, generated
passwords and keys, and deploys everything in dependency order.

Templates are declarative TOML files embedded in the Control Plane binary
(`crates/zefir-control/catalog/<id>.toml`), written from each project's
official documentation and images. Every image is pinned to an exact version
tag; generated secrets never appear in a template.

<!-- catalog:usage -->

## Templates

Verified on 2026-12-22 against each project's official documentation and
registry (tag existence checked through the registry APIs). "Public" means the
template asks for a domain and routes HTTPS to one of its services; the others
stay internal to their project.

| Template | Id | Category | Images | Public |
|---|---|---|---|---|
| ClickHouse | `clickhouse` | database | `clickhouse/clickhouse-server:26.12.4.14` | no |
| MariaDB | `mariadb` | database | `mariadb:12.3.4-noble` | no |
| MongoDB | `mongodb` | database | `mongo:9.0.9-resolute` | no |
| MySQL | `mysql` | database | `mysql:9.7.4` | no |
| PostgreSQL | `postgresql` | database | `postgres:18.7-trixie` | no |
| Redis | `redis` | database | `redis:8.12.2` | no |
| Valkey | `valkey` | database | `valkey/valkey:9.2.2-trixie` | no |
| Activepieces | `activepieces` | automation | `pgvector/pgvector:1.0.0-pg18`, `redis:8.12.2`, `ghcr.io/activepieces/activepieces:0.95.0` | yes |
| n8n | `n8n` | automation | `postgres:18.7`, `n8nio/n8n:3.7.4` | yes |
| Directus | `directus` | cms | `postgres:18.7`, `directus/directus:12.8.0` | yes |
| Ghost | `ghost` | cms | `mysql:8.4.13`, `ghost:6.85.0` | yes |
| WordPress | `wordpress` | cms | `mysql:8.4.13`, `wordpress:7.2.0-php8.3-apache` | yes |
| Metabase | `metabase` | analytics | `postgres:18.7`, `metabase/metabase:v0.66.3.1` | yes |
| Plausible Analytics | `plausible` | analytics | `postgres:16.16-alpine`, `clickhouse/clickhouse-server:24.12.6.70-alpine`, `ghcr.io/plausible/community-edition:v3.2.2` | yes |
| Grafana OSS | `grafana` | monitoring | `grafana/grafana:13.4.1` | yes |
| Prometheus | `prometheus` | monitoring | `prom/prometheus:v3.17.0` | no |
| Uptime Kuma | `uptime-kuma` | monitoring | `louislam/uptime-kuma:2.5.13` | yes |
| Nextcloud | `nextcloud` | storage | `mariadb:12.3.4`, `redis:8.12.2`, `nextcloud:35.0.4-apache` | yes |
| Forgejo | `forgejo` | devtools | `codeberg.org/forgejo/forgejo:17.0.4` | yes |
| Gitea | `gitea` | devtools | `docker.gitea.com/gitea:28.5.0` | yes |
| IT-Tools | `it-tools` | devtools | `corentinth/it-tools:2024.10.22-7ca5933` | yes |
| Keycloak | `keycloak` | security | `postgres:18.7`, `quay.io/keycloak/keycloak:26.8.4` | yes |
| Vaultwarden | `vaultwarden` | security | `vaultwarden/server:1.38.0` | yes |
| listmonk | `listmonk` | communication | `postgres:18.7`, `listmonk/listmonk:v6.2.0` | yes |
| Mattermost | `mattermost` | communication | `postgres:18.7`, `mattermost/mattermost-team-edition:12.2.1` | yes |
| Baserow | `baserow` | productivity | `baserow/baserow:3.0.2` | yes |
| Docmost | `docmost` | productivity | `postgres:18.7`, `redis:8.12.2`, `docmost/docmost:0.98.2` | yes |
| linkding | `linkding` | productivity | `sissbruecker/linkding:1.47.0` | yes |
| Memos | `memos` | productivity | `neosmemo/memos:26.11.3` | yes |
| NocoDB | `nocodb` | productivity | `postgres:18.7`, `redis:8.12.2`, `nocodb/nocodb:2026.12.0` | yes |
| Stirling-PDF | `stirling-pdf` | productivity | `stirlingtools/stirling-pdf:3.6.2` | yes |
| Wiki.js | `wikijs` | productivity | `postgres:18.7`, `ghcr.io/requarks/wiki:3.11.0` | yes |
| Ollama | `ollama` | ai | `ollama/ollama:0.40.25` | no |
| Open WebUI | `open-webui` | ai | `ollama/ollama:0.40.25`, `ghcr.io/open-webui/open-webui:v0.14.3` | yes |
| Meilisearch | `meilisearch` | search | `getmeili/meilisearch:v1.60.2` | no |
| SearXNG | `searxng` | search | `searxng/searxng:2026.12.22-3d7dbb6a3` | yes |
| Typesense | `typesense` | search | `typesense/typesense:30.2` | no |
| Gotify | `gotify` | messaging | `gotify/server:3.2.0` | yes |
| ntfy | `ntfy` | messaging | `binwiederhier/ntfy:v2.39.0` | yes |
| RabbitMQ | `rabbitmq` | messaging | `rabbitmq:4.4.2-management` | yes |
| Adminer | `adminer` | admin | `adminer:6.3.2-standalone` | yes |
| pgAdmin | `pgadmin` | admin | `dpage/pgadmin4:9.20.0` | yes |

### Not in the catalog

| Product | Why |
|---|---|
| MinIO | No maintained official image: community images stopped in October 2025, `minio/minio` is gone from Docker Hub and the GitHub repository is archived. |
| Strapi | No official image: Strapi is a framework you build into your own image (its docs say it builds none). |
| PocketBase | No official image (its docs say so). |
| Supabase | 13 services, configuration files bind-mounted from the host, JWT keys signed with a secret (not a random value), and Postgres exposed on non-HTTP ports. |
| Appwrite | Dozens of services and the Docker socket (for functions), which Zefir never exposes. |
| Outline | Needs an external sign-in provider (OIDC, Slack, Google or SAML): it has no local accounts. |
| Umami | Every new instance starts with the fixed login `admin` / `umami` and no variable changes it: a public admin with a known password until someone signs in. |
| Mealie, Kanboard | Same: a fixed default admin password (`MyPassword`, `admin`). |
| Vikunja | Runs as UID 1000 from a scratch image without its data directories: a fresh named volume is not writable and templates cannot set a user. |
| Excalidraw | Only `latest` and `sha-*` tags: no version to pin. |
| Docker Registry | Authentication needs an htpasswd file (templates mount no files); without it, an open public registry. |
| Jellyfin, Navidrome | They serve a media library from the host, and templates use named volumes only. |
| Portainer, Dozzle, Watchtower | They need the Docker socket, which Zefir never exposes. |

## Template format

One file per template, `crates/zefir-control/catalog/<id>.toml`. Unknown fields
are refused.

```toml
id = "wordpress"                  # = the file name; a slug
name = "WordPress"                # product name, not translated
category = "cms"                  # see below
website = "https://wordpress.org"
docs = "https://hub.docker.com/_/wordpress"   # the official doc it was verified against
tags = ["blog", "php"]            # search keywords

[description]                     # one sentence, in every dashboard language
en = "..."
es = "..."

[notes]                           # optional: what to do after deploying
en = "..."
es = "..."

[[inputs]]                        # optional: values asked at creation
key = "admin_email"               # used as ${input.admin_email}
kind = "email"                    # text (default) | email
label = { en = "Admin email", es = "Correo del administrador" }
default = "admin@example.com"     # optional; without it the input is required

[secrets.db_password]             # generated at creation (OS RNG), never written here
length = 32                       # 16-128 characters
charset = "alphanumeric"          # alphanumeric (default) | hex | base64url

[[services]]
name = "db"                       # service name = host name inside the project network
image = "mysql:8.4.13"            # exact version tag
port = 3306                       # the port the container listens on
public = false                    # true: HTTPS on the domain asked at creation, to `port`
strategy = "stop-first"           # stop-first | blue-green
tier = "critical"                 # critical | normal (default) | expendable
depends_on = []                   # services of this template deployed (and healthy) first
command = ["--some-flag"]         # optional argv replacing the image's CMD
volumes = [{ source = "data", target = "/var/lib/mysql" }]
probe = { kind = "tcp" }          # or { kind = "http", path = "/health", port = 9000 }
stop_grace_secs = 30              # optional

[services.env]                    # plain variables
MYSQL_DATABASE = "wordpress"

[services.secret_env]             # stored as sealed service secrets
MYSQL_PASSWORD = "${secret.db_password}"

[services.connection]             # optional: how clients connect (databases)
scheme = "mysql"
user = "wordpress"
password = "db_password"          # the generated secret holding the password
database = "wordpress"            # optional
port = 3306                       # optional; defaults to the service's port
params = "authSource=admin"       # optional query string
```

Categories: `database`, `automation`, `cms`, `analytics`, `monitoring`,
`storage`, `devtools`, `security`, `communication`, `productivity`, `ai`,
`search`, `messaging`, `admin`.

### Placeholders

| Placeholder | Value | Allowed in |
|---|---|---|
| `${domain}` | the hostname entered for the public service (no scheme; HTTPS is always on, so write `https://${domain}`) | `env`, `secret_env`, `command` (templates with a public service) |
| `${project}` | the project name | `env`, `secret_env`, `command` |
| `${input.<key>}` | a value asked at creation | `env`, `secret_env`, `command` |
| `${secret.<name>}` | a generated secret | `secret_env` only |

A `$` not followed by `{` is kept as is, so a `sh -c` command can expand an
environment variable at start. That is how a secret reaches a command line
without being written in the (plain) command:

```toml
command = ["sh", "-c", "exec docker-entrypoint.sh redis-server --requirepass \"$REDIS_PASSWORD\""]
[services.secret_env]
REDIS_PASSWORD = "${secret.password}"
```

### Rules

Every template is validated when the Control Plane starts (it refuses to start
on a broken template) and by the test
`templates::tests::every_template_file_is_embedded_and_valid`:

- the id matches the file name and every file is listed in `src/templates/embedded.rs`;
- images parse and pin an exact version: no tag, `latest`, `stable`, `edge`,
  `main`, `nightly`, `beta`, `next` or a bare major (`8`, `v1`) is refused;
- **no hardcoded secrets**: a plain `env` variable whose name contains
  `PASSWORD`, `SECRET`, `TOKEN`, `API_KEY`, `PRIVATE_KEY`, `MASTER_KEY` or
  `ENCRYPTION_KEY` must be empty, no plain value may hold a URL with
  credentials, `${secret.*}` is refused outside `secret_env`, and every
  `secret_env` value must use at least one generated secret;
- every `${secret.*}`, `${input.*}`, `depends_on` and `connection.password`
  reference exists, and every declared secret and input is used;
- no dependency cycle; service names are unique slugs; ports are 1-65535;
  at most one public service; databases (and any service with a
  `connection`) use `stop-first`;
- volume targets are absolute and unique per service; `http` probes have a
  `/path`, `tcp` probes none;
- the description, notes and input labels exist in every dashboard language
  (`en`, `es`).

Excluded by policy, whatever the product: the Docker socket, privileged mode,
host networking, extra capabilities, devices, host paths, non-HTTP public
ports, fixed default admin passwords no variable can change, and images
without version tags.

## Adding a template

1. Read the product's official self-hosting documentation and image page:
   image name, the newest stable **exact** tag (check it exists in the
   registry), the port, the data directories, the variables it reads at first
   start (user, password, database, keys and their formats), a health path
   that answers 2xx/3xx without signing in, and whether it needs anything the
   policy above excludes.
2. Write `crates/zefir-control/catalog/<id>.toml` from scratch. Put every
   password and key in `[secrets.*]` + `secret_env`; databases get `stop-first`,
   `tier = "critical"`, a `tcp` probe and a `[services.connection]` block; give
   apps `depends_on` on their databases. Write `notes` for anything the
   operator must do (first sign-up, default users, limits).
3. Add the file to `src/templates/embedded.rs` and the table above.
4. Run `cargo test -p zefir-control templates`.

## API

All catalog routes need the `admin` scope.

- `GET /api/v1/templates`: every template, sorted by name.
- `GET /api/v1/templates/{id}`: one template (`404` if unknown).

See [api.md](api.md#service-catalog) for the response shape.
