# Service catalog

One-click templates for databases and popular self-hosted apps: pick
PostgreSQL, WordPress or n8n, enter a project name (and a domain for apps with
a web interface) and Zefir creates the project, its services, generated
passwords and keys, and deploys everything in dependency order.

Templates are declarative TOML files embedded in the Control Plane binary
(`crates/zefir-control/catalog/<id>.toml`), written from each project's
official documentation and images. Every image is pinned to an exact version
tag; generated secrets never appear in a template.

## Using the catalog

In the dashboard: **New service** → **Database** or **Catalog** (see
[dashboard](dashboard.md#service-catalog)). From the CLI: `zefir catalog list`,
`zefir catalog show <id>`, `zefir catalog deploy <id> <project>` (see
[cli](cli.md#catalog)). Through the API: `POST /api/v1/templates/{id}/instantiate`.

Instantiating a template:

1. **Checks the input**: the project name (a slug that must **not** exist: a
   template never writes into an existing project), the domain (required when
   the template has a public service, refused otherwise), the node, and the
   template's inputs. Nothing is created when a check fails.
2. **Generates the secrets** the template declares with the operating system's
   random generator.
3. **Creates the project** (display name defaulting to the template name) and
   every service: image, port, strategy, tier, probe, command, plain variables,
   volumes named `<project>-<service>-<source>` (Docker volume names are global
   to a host: two instances never share data), the domain on the public
   service, and every service on the chosen node (`node:<name>`; without one,
   the default node). Secret variables are stored **sealed, as service
   secrets**. For a database, the full connection URL is also stored as the
   **project secret** `<SERVICE>_URL` (for example `DB_URL`). If anything fails
   here, the project is deleted again.
4. **Deploys in dependency order**, in the background: services are grouped in
   levels (a service comes after everything in its `depends_on`); a level is
   deployed when every rollout of the previous one succeeded. If a deployment
   fails, the chain stops: the remaining services stay created but undeployed,
   with the failure in their deployment history; fix the cause and deploy them
   by hand. A Control Plane restart during the chain also leaves the remaining
   services undeployed.
5. **Returns the generated secrets once**, with where each one is used
   (`db/POSTGRES_PASSWORD`). They are never shown again (see below).

Follow the deployments on the project page, or with `zefir catalog deploy`,
which waits for them.

### Generated secrets are shown once

The instantiation response is the only place a generated password or key ever
appears in plaintext, like an API token at creation. There is no "reveal"
endpoint: that would be the first API returning a stored secret, so a stolen
admin session could read every database password at any time instead of only
those of the instantiations it performs. Save the values you need (an admin
password, n8n's encryption key) in your password manager.

Most of the time you do not need them:

- **Other services of the project** get a database's full URL by listing the
  project secret `<SERVICE>_URL` in their secrets (for example `DB_URL`): the
  value is injected as an environment variable without anyone seeing it.
- **The service page** shows a copyable URL with `<password>` in place of the
  password (`postgresql://app:<password>@db:5432/app`), the service secret
  holding the password and the project secret holding the URL.
- **A lost password** can be reset like on any server: `docker exec` into the
  database container and change it, then set the new value with
  `zefir secrets set` on the service and the project.

Rotating a database password through Zefir alone does not work: database
images apply `POSTGRES_PASSWORD` and friends **only when the data directory is
first initialized**. Change the password inside the database first, then the
secrets.

### Networking

Services of a template run in one project, on one node, and reach each other by
**service name** on the project network: WordPress connects to `db:3306`,
Open WebUI to `http://ollama:11434` (see [networking](networking.md)).

- **Same project**: every service reaches every other one by name, on any port.
- **Other projects**: internal services (databases, caches) are **not**
  reachable: each project has its own bridge network. Public services of
  different projects share the edge network, so they can reach each other's
  HTTP port by container name (`zefir-<project>--<service>`); never rely on
  that for a database. To use a catalog database from your own app, create the
  app as a service **in the database's project** (New service → From image) and
  list `DB_URL` in its secrets.
- **Other nodes**: bridge networks are per node, so a template always places
  all its services on the same node.

### Things to know

- **First sign-up becomes admin** for several apps (Gitea, Forgejo, Uptime
  Kuma, Memos, Baserow, NocoDB, Mattermost, n8n, Plausible, Activepieces,
  WordPress, Ghost, Metabase, Docmost): the template `notes` say so. Finish the
  setup right after deploying, before someone else finds the domain.
- **Reused volumes.** Zefir never deletes volumes. Instantiating again with the
  name of a deleted project reuses its volumes, and the databases keep their
  old passwords (the new generated ones are ignored), so the apps cannot
  connect. Remove the old volumes first (`docker volume ls | grep <project>-`,
  `docker volume rm …`) or choose another project name.
- **Slow first starts.** A deployment fails when the probe does not pass within
  the node's `deploy.readiness_timeout_secs` (120 s by default; the image pull
  does not count). Open WebUI, Baserow, Plausible and Nextcloud can take longer
  on a small server: raise the timeout in the node configuration and deploy the
  service again.
- **Caches without a password.** The Redis services inside app templates
  (Activepieces, Docmost, NocoDB, Nextcloud) have no password: they are only
  reachable from their own project. The standalone Redis and Valkey templates
  generate one.
- **HTTP only.** Public services get HTTPS through Caddy; SSH (Git clone over
  SSH), SMTP, UDP (Mattermost calls) and other non-HTTP ports are not
  published.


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
logo = "wordpress.svg"            # = "<id>.svg", in catalog/logos/ (see Logos)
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
  (`en`, `es`);
- `logo` is `<id>.svg`, the file exists in `catalog/logos/` and is listed in
  `embedded.rs` (`every_template_has_an_embedded_inert_logo`), and it is an
  inert SVG: no script, `<style>`, `<image>`, `<use>`, link, `href`, `url(…)`,
  event handler or entity declaration, at most 32 KiB.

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
3. Add a logo `catalog/logos/<id>.svg` (see [Logos](#logos)).
4. Add both files to `src/templates/embedded.rs` and the template to the table
   above.
5. Run `cargo test -p zefir-control templates`.

### Logos

Every template has a 64×64 SVG badge, compiled into the binary and served by
`GET /api/v1/templates/{id}/logo` (admin scope, `image/svg+xml`, with a
Content-Security-Policy that forbids any active content). Nothing is loaded from
a CDN: the dashboard's CSP only allows images from its own origin.

- **Brand marks** come from [Simple Icons](https://simpleicons.org) 15.0.0,
  released under **CC0 1.0** (public domain): the icon's path in white or near
  black on a rounded square of the brand's color from Simple Icons' data.
- Products Simple Icons does not have (Activepieces, Docmost, Gotify, IT-Tools,
  linkding, Memos, NocoDB, Open WebUI, pgAdmin, Stirling-PDF, Typesense,
  Valkey) get a generated **monogram** badge: two letters on a colored rounded
  square, drawn for Zefir (no third-party artwork).
- The names and logos are **trademarks of their owners**, used only to identify
  the product a template deploys; they imply no endorsement (see Simple Icons'
  [legal disclaimer](https://github.com/simple-icons/simple-icons/blob/develop/DISCLAIMER.md)).
  An owner who prefers that their mark is not shown can ask for a monogram
  instead.

## API

All catalog routes need the `admin` scope.

- `GET /api/v1/templates`: every template, sorted by name.
- `GET /api/v1/templates/{id}`: one template (`404` if unknown).
- `POST /api/v1/templates/{id}/instantiate`: creates a project from it
  (audited as `template.instantiate`, without the body or the response).

See [api.md](api.md#service-catalog) for the response shape.
