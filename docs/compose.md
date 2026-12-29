# Docker Compose import

Turn a Docker Compose file into a **new** Zefir project: paste it, read what it
would become, solve what is in the way, and create it. A preview stores and
starts nothing.

Zefir is not Compose. What it cannot do the same way it refuses, with the line
and the reason, instead of starting an application that quietly runs without its
configuration or as another user. Many published files therefore need an edit:
deleting a line is how you accept losing it.

- From the dashboard: **Projects → Import Compose file**
  (see [dashboard](dashboard.md#compose-import)).
- From the CLI: `zefir compose preview compose.yml`, then
  `zefir compose import compose.yml shop --domain web=shop.example`
  (see [cli](cli.md#compose)).
- Through the API: `POST /api/v1/compose/preview` and `/compose/import`
  (see [api](api.md#docker-compose-import)).

It needs the `admin` role: the file decides images, mounts and secrets.

## An example

```yaml
services:
  web:
    image: ghcr.io/acme/shop:1.4
    restart: unless-stopped
    ports: ["8080:3000"]
    environment:
      DATABASE_URL: postgres://shop:${DB_PASSWORD}@db/shop
    volumes: ["uploads:/app/uploads"]
  db:
    image: postgres:18
    restart: unless-stopped
    environment:
      POSTGRES_USER: shop
      POSTGRES_PASSWORD: ${DB_PASSWORD}
    volumes: ["data:/var/lib/postgresql"]
volumes:
  uploads:
  data:
```

With `DB_PASSWORD=…` as its variables and the domain `shop.example` for `web`,
this becomes a project with two services. `db` is deployed first, because the URL
of `web` uses it as a host. `POSTGRES_PASSWORD` and `DATABASE_URL` are stored as
sealed secrets. `web` is served on its domain through port 3000, and port 8080 is
**not** opened on the server.

## The preview

Everything the file says that matters is one of:

- **To solve** (`blocker`): the project cannot be created until it changes.
- **Warning**: it is left out, and the text says what that means.
- **Note**: how something was translated.

A key Zefir does not know is to solve too, in case it is a typo or something new.
Only `x-…` extensions are skipped in silence.

The import creates exactly what was previewed: the preview returns a `digest` of
the whole plan, and the import only accepts the same one. If the text, a value or
a decision changed, or the server restarted meanwhile, preview it again.

## Variables

`${NAME}` is replaced as Compose does (`:-`, `-`, `:?`, `?`, `:+`, `+`, nested
defaults, `$$` for a dollar sign), with two differences:

- **Values come only from the `.env` text you give** (and
  `COMPOSE_PROJECT_NAME`), never from the server's own environment.
- A variable **without a value or a default is to solve**, not an empty text: it is
  usually a forgotten password. Write `NAME=` if it should be empty.

`env_file`: give the contents of each file the Compose file names. Later files win
and `environment` wins over all.

Compose rewrites some values that are not in quotes: `0755` becomes `493` and
`1.10` becomes `1.1`. Zefir asks for the quotes instead of guessing.

## Secrets

Every user can read a service's image, command and paths, but nobody can read a
sealed secret. A variable is sealed when

1. its name or value looks like a credential (`DB_PASSWORD`, a URL with a password);
2. or a credential was put into it with `${…}`, whatever its name;
3. or you say so.

You can change it in both directions. The preview shows the value of plain
variables only.

A credential used anywhere else is to solve. For a **command**, pass it as a
variable and let a shell inside the container expand it. `$$` keeps the dollar
sign for that shell:

```yaml
services:
  cache:
    image: redis:8
    command: ["sh", "-c", "exec docker-entrypoint.sh redis-server --requirepass \"$$REDIS_PASSWORD\""]
    environment:
      REDIS_PASSWORD: ${REDIS_PASSWORD}
```

- The image needs a shell, and an entrypoint that runs the command it is given.
  With an image whose entrypoint is the program itself, such as
  `traefik/whoami`, `sh` is only passed to it as an argument. Look for a variable
  or a file the program reads the credential from.
- **Call the image's own entrypoint script**, if it has one, before the program, as
  above. Without it the official Redis image runs as `root` instead of `redis`.
  `docker inspect -f '{{json .Config.Entrypoint}}' IMAGE` shows it.

A password written directly in a command is imported with a warning: Zefir cannot
seal it.

## Volumes

| In the file | In Zefir |
|---|---|
| `data:/path` | The volume `<project>--data` |
| `./data:/path` | There is no such directory on the server. You can start with an **empty volume** instead |
| `./app.conf:/path` | To solve: it looks like a configuration file, or is read-only or under `/etc`, so an empty volume would not do. Put it on the server and use its absolute path |
| `/srv/media:/path` | That directory of the server, after you **confirm that exact path**. It must exist |
| `/var/run/docker.sock`, `/`, `/proc`, Docker's and Zefir's directories | Never: they give control of the server (see [security](security.md)) |
| `/etc/…`, `/usr/…` | Only with `:ro` |
| `/path` alone, `external`, `name`, other drivers | To solve |

**Existing volumes keep their data.** Zefir never deletes a volume, so a project
with the name of a deleted one finds its old data, and its database keeps its *old*
password. Use another project name to start clean.

A service that writes to a volume or a path is stopped before its new version starts
(`stop-first`); the others are replaced without downtime.

## Names and networks

Services reach each other by the name they have in the file, all on the same node.

- Names must be Zefir names: lowercase letters, digits and `-`, at most 20
  characters. Zefir suggests one and lists the lines with the old name, but does not
  rename: another service, or a default inside an image, could look for it.
- `container_name`, `hostname`, aliases and `links` aliases do not resolve. That is a
  warning, or to solve if something in the file uses the name as a host.
- A project has one network, so services the file keeps apart can reach each other.
  If **every** network is `internal: true`, the project has no way out.
- **No port is opened on the server.** Give a service a domain to reach it over HTTP.
  UDP and other TCP protocols cannot be reached from outside.

## Order and readiness

`depends_on` is kept, and Zefir waits until a service is ready before deploying what
needs it. Without it, Zefir also deploys first a service that a variable uses as a
host (`//db`, `@db`, `db:5432`, or `DB_HOST: db`), and says so.

Health commands are not run. An internal service is ready when its port accepts
connections, if the file names exactly one or it is a known database; otherwise, when
it keeps running. You can set the port, or 0 for none.

If a deployment fails, the rest are not deployed. The project **stays**, with the error
on the service's page: fix it, deploy it, then the others.

## What each key becomes

| Keys | Result |
|---|---|
| `image`, `command`, `environment`, `env_file`, `depends_on`, `volumes`, `stop_grace_period`, `profiles` | Translated |
| `ports`, `expose` | The port for a domain and for readiness; not published |
| `restart` | Always restarted; a warning if the file says otherwise |
| `healthcheck`, `labels`, `logging`, `tmpfs`, `init`, `tty`, `platform`, `develop`… | Left out with a warning. Domains in Traefik labels are suggested |
| Limits: `mem_limit`, `cpus`, `ulimits`, `shm_size`, `deploy.resources`… | Left out with a warning |
| `build` | To solve; a warning if there is also an `image`, which must be in a registry. To build from source see [GitHub sources](github.md) |
| `entrypoint`, `user`, `working_dir`, `group_add`, `umask`, `stop_signal` | To solve: the program would run differently |
| `privileged`, `cap_add`, `devices`, `pid`, `ipc`, `sysctls`, `runtime`… | To solve: access to the server |
| `cap_drop`, `security_opt`, `read_only` | To solve: a protection would be lost |
| `network_mode`, `extra_hosts`, `dns`, `mac_address`, fixed addresses | To solve: Zefir manages the network |
| `secrets`, `configs` | To solve: use the plain variable instead of its `…_FILE` form |
| `deploy.replicas` or `scale` above 1, `deploy.placement` | To solve: one container per node |
| `extends`, `include`, `models`, `provider`, hooks | To solve |

## Limits

256 KiB for the Compose file, 20 env files of 64 KiB, 50 services, 32 levels of nesting,
and 20 000 values and 1 MiB of text once YAML aliases are expanded. The text of all
values may take 512 KiB after replacing variables.
